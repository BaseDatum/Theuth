import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { DropdownMenu, DropdownMenuContent } from '@/components/ui/dropdown-menu'
import { RpcError } from '@/rpc/client'
import { type Discovery, type DiscoveryDocument, disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { ChatSharesList } from './ChatSharesList'
import { GuestAskedLine, GuestMessage } from './GuestMessage'
import { PresenceChip } from './PresenceChip'
import { ShareChatDialog, ShareChatItem } from './ShareChatDialog'
import { SharedBanner } from './SharedBanner'
import type { ChatShare, ChatShareCreated, ChatSharePresence } from './chatshare-wire'

const navigate = vi.fn()
vi.mock('@tanstack/react-router', () => ({ useNavigate: () => navigate }))

const tick = () => new Promise<void>((r) => setTimeout(r, 0))
/** Act, then settle in fresh act scopes: a query starts in the effect the first scope commits, and its answer lands in
 * a later one. */
const run = async (fn: () => unknown) => {
  await act(async () => {
    await fn()
  })
  for (let i = 0; i < 4; i++)
    await act(async () => {
      await tick()
      await tick()
    })
}

const NOW = Date.now()
const share = (over: Partial<ChatShare> = {}): ChatShare => ({
  id: 'cs1',
  session: 's1',
  mode: 'interact',
  ceiling: 'read_only',
  key_required: true,
  label: 'For Ana',
  host: 'chat.sky.tun.zip',
  created_ms: NOW - 60_000,
  expires_ms: NOW + 24 * 3_600_000,
  ended_ms: null,
  ended_by: null,
  created_by: 'ui',
  state: 'live',
  viewers: 2,
  ...over,
})
const PRESENCE: ChatSharePresence[] = [
  {
    type: 'ChatSharePresence',
    share: 'cs1',
    session: 's1',
    count: 2,
    viewers: [
      { guest: 'g_1', name: 'Ana', since_ms: NOW - 120_000, sockets: 1 },
      { guest: 'g_2', name: 'Bob', since_ms: NOW - 60_000, sockets: 1 },
    ],
  },
]
const CREATED: ChatShareCreated = { share: share({ mode: 'observe', ceiling: null }), url: 'https://chat.sky.tun.zip/c/#Q2hhdFNoYXJlVG9rZW4x', key: 'ABCD-EFGH' }

/** The engine: `chat_share_*` answered from `answers`, every call recorded. */
let answers: Record<string, (params: unknown[]) => unknown>
const call = vi.fn(async (method: string, params: unknown[]) => {
  const a = answers[method]
  if (!a) throw new RpcError(-32601, `no ${method}`)
  return a(params)
})
const writeText = vi.fn(async () => undefined)

function doc(methods: string[]): DiscoveryDocument {
  return {
    openrpc: '1.3.2',
    info: { title: 't', version: '1' },
    methods: methods.map((name) => ({ name, params: [], result: { schema: true, 'x-theuth-receiverSchema': true } })),
    components: { schemas: {} },
    'x-theuth': { protocolVersion: { major: 1, minor: 0 }, plugins: [], events: [], subscriptions: [] },
  } as unknown as DiscoveryDocument
}
const readyWith = (methods: string[]): Discovery => ({ phase: 'ready', capabilities: null, document: doc(methods), unavailable: new Set() })

let unmount = async () => {}
async function mount(node: ReactNode) {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const render = (n: ReactNode) => run(() => root.render(h(QueryClientProvider, { client: qc }, n)))
  await render(node)
  unmount = () => run(() => root.unmount())
  return render
}
const text = () => document.body.textContent ?? ''
const button = (name: string | RegExp) =>
  [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => (typeof name === 'string' ? b.textContent?.trim() === name || b.getAttribute('aria-label') === name : name.test(b.textContent ?? '')))
const click = (el: Element | undefined) => run(() => el!.dispatchEvent(new MouseEvent('click', { bubbles: true })))
const calls = (method: string) => call.mock.calls.filter(([m]) => m === method).map(([, p]) => p)

beforeEach(() => {
  vi.clearAllMocks()
  vi.stubGlobal('navigator', { clipboard: { writeText } })
  answers = {
    chat_share_list: () => [share()],
    chat_share_presence: () => PRESENCE,
    chat_share_create: () => CREATED,
    chat_share_revoke: ([id]) => [share({ id: String(id), state: 'ended' })],
    chat_share_rotate_key: () => ({ ...CREATED, share: share(), key: 'WXYZ-2345' }),
    chat_share_link: () => ({ url: CREATED.url }),
  }
  useConnection.setState({ client: { call } as never, discovery: readyWith(['chat_share_create', 'chat_share_list', 'chat_share_presence']) })
})
afterEach(async () => {
  await unmount()
  useConnection.setState({ client: null, discovery: disconnected() })
  vi.unstubAllGlobals()
  document.body.innerHTML = ''
})

describe('ShareChatDialog', () => {
  const open = () => mount(h(ShareChatDialog, { session: 's1', title: 'Release notes', open: true, onOpenChange: () => {} }))

  test('defaults: observe, 24h, key on, no ceiling, no label', async () => {
    answers.chat_share_list = () => []
    await open()
    expect(document.querySelector('[aria-label="Mode"] [data-state="on"]')?.textContent).toBe('Observe')
    expect(document.querySelector('[aria-label="Expires"] [data-state="on"]')?.textContent).toBe('24h')
    expect(document.querySelector('[role="switch"]')?.getAttribute('aria-checked')).toBe('true')
    expect(text()).not.toContain('What their turns may do')
    await click(button(/Create link/))
    expect(calls('chat_share_create')).toEqual([['s1', 'observe', '24h', true, null, null]])
  })

  test('interact asks for a ceiling (read only by default); destructive needs the explicit press and warns', async () => {
    await open()
    await click(button('Interact'))
    expect(text()).toContain('What their turns may do')
    expect(document.querySelector('[role="alert"]')).toBeNull()
    await click(button('Can delete'))
    expect(document.querySelector('[role="alert"]')?.textContent).toMatch(/including deleting/)
    await click(button(/Create link/))
    expect(calls('chat_share_create')).toEqual([['s1', 'interact', '24h', true, 'destructive', null]])
  })

  test('the result shows the link and the key once, with copy buttons; closing forgets the key', async () => {
    let shown = true
    const node = () => h(ShareChatDialog, { session: 's1', title: 'Release notes', open: shown, onOpenChange: (o: boolean) => (shown = o) })
    const render = await mount(node())
    await click(button(/Create link/))
    const created = document.querySelector('[data-chatshare-created]')!
    expect(created.querySelector('[data-chatshare-value="Link"]')?.textContent).toBe(CREATED.url)
    expect(created.querySelector('[data-chatshare-value="Access key"]')?.textContent).toBe('ABCD-EFGH')
    expect(created.textContent).toContain('You won’t see the key again')
    await click(button('Copy key'))
    expect(writeText).toHaveBeenLastCalledWith('ABCD-EFGH')
    await click(button('Copy link'))
    expect(writeText).toHaveBeenLastCalledWith(CREATED.url)
    await click(button('Done'))
    expect(shown).toBe(false)
    await render(node())
    shown = true
    await render(node())
    expect(document.querySelector('[data-chatshare-created]')).toBeNull()
    expect(text()).not.toContain('ABCD-EFGH')
  })

  test('with the key off the result says anyone with the link can open it', async () => {
    answers.chat_share_create = () => ({ ...CREATED, share: share({ key_required: false }), key: null })
    await open()
    await click(document.querySelector('[role="switch"]')!)
    await click(button(/Create link/))
    expect(calls('chat_share_create')[0]![3]).toBe(false)
    expect(document.querySelector('[data-chatshare-value="Access key"]')).toBeNull()
    expect(text()).toContain('No access key')
  })

  test('sharing not set up: the engine’s refusal and the way to Settings › Sharing', async () => {
    answers.chat_share_create = () => {
      throw new RpcError(-32000, 'Public sharing is off in Settings › Sharing')
    }
    await open()
    await click(button(/Create link/))
    expect(document.querySelector('[role="alert"]')?.textContent).toContain('Public sharing is off')
    await click(button('Open Settings › Sharing'))
    expect(navigate).toHaveBeenCalledWith({ to: '/settings/$tab', params: { tab: 'sharing' } })
  })
})

describe('ChatSharesList', () => {
  test('Stop revokes that link; New key shows the new key once', async () => {
    await mount(h(ChatSharesList, { session: 's1' }))
    const row = document.querySelector('[data-chatshare="cs1"]')!
    expect(row.textContent).toContain('For Ana')
    expect(row.textContent).toContain('interact · read only · key · expires in 24 h · 2 viewers')
    await click(button('New key'))
    expect(calls('chat_share_rotate_key')).toEqual([['cs1', true]])
    expect(document.querySelector('[data-chatshare-newkey]')?.textContent).toContain('WXYZ-2345')
    await click(button('Stop'))
    expect(calls('chat_share_revoke')).toEqual([['cs1']])
  })

  test('a locked link says why and how to reopen it', async () => {
    answers.chat_share_list = () => [share({ state: 'locked' })]
    await mount(h(ChatSharesList, { session: 's1' }))
    expect(text()).toContain('Locked after too many wrong keys')
  })
})

describe('SharedBanner and PresenceChip', () => {
  test('banner: "Shared · interact · 2 viewers"; Stop sharing ends every link of the chat', async () => {
    await mount(h(SharedBanner, { session: 's1' }))
    expect(document.querySelector('[data-chatshare-banner] [role="status"]')?.textContent).toBe('Shared · interact · 2 viewers')
    await click(button('Stop sharing'))
    expect(calls('chat_share_revoke')).toEqual([['session:s1']])
  })

  test('banner and chip are absent while the chat has no live link', async () => {
    answers.chat_share_list = () => [share({ state: 'ended' })]
    await mount(h('div', null, h(SharedBanner, { session: 's1' }), h(PresenceChip, { session: 's1', mode: 'full' })))
    expect(document.querySelector('[data-chatshare-banner]')).toBeNull()
    expect(document.querySelector('[data-chatshare-presence]')).toBeNull()
  })

  test('chip: who is viewing and how many', async () => {
    await mount(h(PresenceChip, { session: 's1', mode: 'full' }))
    const chip = document.querySelector('[data-chatshare-presence]')!
    expect(chip.getAttribute('data-chatshare-presence')).toBe('2')
    expect(chip.textContent).toBe('Ana, Bob viewing')
  })
})

describe('Share chat… menu item', () => {
  const menu = (here = true) => h(DropdownMenu, { open: true }, h(DropdownMenuContent, null, h(ShareChatItem, { here, onSelect: () => {} }), h('span', null, 'other')))

  test('shown when the engine offers chat_share_create', async () => {
    await mount(menu())
    expect(text()).toContain('Share chat…')
  })

  test('hidden on an engine without it, and for a chat that runs on another machine', async () => {
    useConnection.setState({ discovery: readyWith(['list_sessions']) })
    await mount(menu())
    expect(text()).not.toContain('Share chat…')
    await unmount()
    useConnection.setState({ discovery: readyWith(['chat_share_create']) })
    await mount(menu(false))
    expect(text()).not.toContain('Share chat…')
  })
})

describe('guest attribution', () => {
  test('a guest’s message shows the name and the guest badge', async () => {
    await mount(h(GuestMessage, { guest: { share: 'cs1', guest: 'g_1', name: 'Ana' }, text: 'Can you summarise?' }))
    const row = document.querySelector('[data-chatshare-guest="g_1"]')!
    expect(row.textContent).toBe('AnaguestCan you summarise?')
  })

  test('an approval a guest turn raised says whose message it was answering; the owner’s own says nothing', async () => {
    await mount(h('div', null, h(GuestAskedLine, { approval: { id: 'a', requested_by: { share: 'cs1', guest: 'g_1', name: 'Ana' } } }), h(GuestAskedLine, { approval: { id: 'b' } })))
    const lines = document.querySelectorAll('[data-chatshare-asked-by]')
    expect(lines).toHaveLength(1)
    expect(lines[0]!.textContent).toBe('asked while answering Ana (shared link)')
  })
})
