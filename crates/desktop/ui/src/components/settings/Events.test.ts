// 231 §5: Settings › Sharing › Events against a mocked RPC engine — receiver card, endpoints list,
// empty state, Approve calling `events_endpoint_approve`, enable switch, masked secret reveal,
// and recent events dry-run + replay.
import './test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { EndpointView, EventRecord, Match, ReceiverView, SecretReveal } from '@/rpc/bindings/method.webhooks.output'
import { EventsTab, approvalLabel, endpointUrl, formatBytes, replayCandidates } from './Events'

const SHA_A = 'a'.repeat(64)
const SHA_B = 'b'.repeat(64)

const makeReceiver = (over: Partial<ReceiverView> = {}): ReceiverView => ({
  host: 'events.sky.tun.zip',
  url: 'https://events.sky.tun.zip',
  engine: 'studio',
  state: 'live',
  share_id: 'sh_1',
  bytes: 2048,
  ...over,
})

const makeEndpoint = (over: Partial<EndpointView> = {}): EndpointView => ({
  name: 'github-theuth',
  id: 'k7Qx2mPa9rTe4vWb',
  url: 'https://events.sky.tun.zip/k7Qx2mPa9rTe4vWb',
  scheme: 'github',
  secret: 'events.github-theuth',
  enabled: true,
  note: 'GitHub App for skymoore/theuth',
  sha256: SHA_A,
  approval: 'approved',
  approved_at: '2026-12-01T00:00:00Z',
  approved_via: 'desktop',
  error: null,
  counters: {
    accepted: 12,
    rejected: { unauthorized: 2 },
    bytes: 4096,
    last_ms: Date.now() - 120_000,
  },
  ...over,
})

const makeEvent = (over: Partial<EventRecord> = {}): EventRecord => ({
  id: 'ev_01J00000000000000000000001',
  endpoint: 'github-theuth',
  delivery_id: 'deliv-abc-123',
  event_type: 'pull_request',
  received_ms: Date.UTC(2026, 11, 1, 2, 0, 0),
  visitor_ip: '140.82.115.10',
  bytes: 1536,
  status: 'dispatched',
  matched: [{ routine: 'pr-review', outcome: 'fired', reason: null, target: { Session: 'ses_1' } }],
  ...over,
})

const state = vi.hoisted(() => ({
  calls: [] as [string, unknown[]][],
  receiver: null as ReceiverView | null,
  endpoints: [] as EndpointView[],
  events: [] as EventRecord[],
  dryRun: [] as Match[],
  replay: [] as Match[],
  secret: null as SecretReveal | null,
}))

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({
    events_receiver_status: async () => {
      state.calls.push(['events_receiver_status', []])
      return state.receiver!
    },
    events_receiver_enable: async (name?: string | null) => {
      state.calls.push(['events_receiver_enable', name !== undefined ? [name] : []])
      state.receiver = { ...state.receiver!, state: 'live' }
      return state.receiver
    },
    events_receiver_disable: async () => {
      state.calls.push(['events_receiver_disable', []])
      state.receiver = { ...state.receiver!, state: 'stopped' }
      return state.receiver
    },
    events_list: async () => {
      state.calls.push(['events_list', []])
      return state.endpoints
    },
    events_log: async (endpoint?: string | null, limit?: number | null) => {
      state.calls.push(['events_log', [endpoint ?? null, limit ?? null]])
      return endpoint ? state.events.filter((e) => e.endpoint === endpoint) : state.events
    },
    events_endpoint_approve: async (name: string, sha256?: string | null) => {
      state.calls.push(['events_endpoint_approve', [name, sha256 ?? null]])
      const ep = state.endpoints.find((e) => e.name === name)!
      const next: EndpointView = { ...ep, approval: 'approved', approved_at: '2026-12-01T02:00:00Z', approved_via: 'desktop' }
      state.endpoints = state.endpoints.map((e) => (e.name === name ? next : e))
      return next
    },
    events_endpoint_set_enabled: async (name: string, enabled: boolean) => {
      state.calls.push(['events_endpoint_set_enabled', [name, enabled]])
      const ep = state.endpoints.find((e) => e.name === name)!
      const next: EndpointView = { ...ep, enabled }
      state.endpoints = state.endpoints.map((e) => (e.name === name ? next : e))
      return next
    },
    events_secret_reveal: async (name: string) => {
      state.calls.push(['events_secret_reveal', [name]])
      return state.secret ?? { name, secret: `events.${name}`, value: 'super-secret-value-123' }
    },
    events_dry_run: async (eventId: string, routine?: string | null) => {
      state.calls.push(['events_dry_run', [eventId, routine ?? null]])
      return state.dryRun
    },
    events_replay: async (eventId: string, routine: string) => {
      state.calls.push(['events_replay', [eventId, routine]])
      return state.replay
    },
  }),
}))

vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn(), warning: vi.fn() }) }))
notifyManager.setScheduler(queueMicrotask)

let unmount: (() => void) | null = null

beforeEach(() => {
  state.calls.length = 0
  state.receiver = makeReceiver()
  state.endpoints = []
  state.events = []
  state.dryRun = []
  state.replay = []
  state.secret = null
})

afterEach(() => {
  unmount?.()
  unmount = null
  document.body.innerHTML = ''
})

async function mount() {
  const el = document.createElement('div')
  document.body.append(el)
  const root = createRoot(el)
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  await act(async () => root.render(createElement(QueryClientProvider, { client: qc, children: createElement(EventsTab, { focus: null }) })))
  await vi.waitFor(() => expect(el.querySelector('[data-receiver-status]')).not.toBeNull())
  unmount = () => {
    act(() => root.unmount())
    el.remove()
  }
  const button = (scope: ParentNode, label: string) =>
    [...scope.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === label || b.getAttribute('aria-label') === label)
  const click = (b: HTMLElement | undefined) => act(async () => b!.click())
  return { el, button, click }
}

const calls = (method: string) => state.calls.filter(([m]) => m === method).map(([, args]) => args)

test('renders receiver card and empty endpoints guidance when no endpoints exist', async () => {
  state.receiver = makeReceiver({ state: 'stopped', url: '', host: 'events.sky.tun.zip', engine: 'macbook' })
  state.endpoints = []
  state.events = []
  const { el, button, click } = await mount()

  expect(el.textContent).toContain('Off — https://events.sky.tun.zip is not reachable')
  expect(el.textContent).toContain('engine macbook')
  expect(el.querySelector('[data-receiver-warning]')?.textContent).toContain('Receiver is stopped')
  expect(el.textContent).toContain('Events are delivered only while this engine is online. Host receivers on an always-on machine.')
  expect(el.textContent).toContain('Ask theuth to create a webhook endpoint')
  expect(el.textContent).toContain('~/.theuth/events/<name>.yaml')
  expect(button(el, 'Turn off')).toBeUndefined()

  await click(button(el, 'Turn on receiver'))
  await vi.waitFor(() => expect(calls('events_receiver_enable')).toHaveLength(1))
})

test('live and starting receiver shows destructive Turn off button that calls events_receiver_disable', async () => {
  state.receiver = makeReceiver({ state: 'live', url: 'https://events.sky.tun.zip', host: 'events.sky.tun.zip' })
  const { el, button, click } = await mount()

  expect(button(el, 'Turn on receiver')).toBeUndefined()
  const offBtn = button(el, 'Turn off')!
  expect(offBtn).toBeDefined()
  expect(offBtn.dataset.variant).toBe('destructive')

  await click(offBtn)
  await vi.waitFor(() => expect(calls('events_receiver_disable')).toHaveLength(1))
  await vi.waitFor(() => expect(el.textContent).toContain('Off — https://events.sky.tun.zip is not reachable'))
  expect(button(el, 'Turn on receiver')).toBeDefined()
  expect(button(el, 'Turn off')).toBeUndefined()
})

test('renders endpoints with scheme, URL, counters, and Approve calls events_endpoint_approve with name and sha256', async () => {
  const approved = makeEndpoint({ name: 'github-theuth', approval: 'approved', enabled: true })
  const pending = makeEndpoint({
    name: 'stripe-billing',
    id: 'Ab12Cd34Ef56Gh78',
    url: '/Ab12Cd34Ef56Gh78',
    scheme: 'stripe',
    approval: 'pending',
    sha256: SHA_B,
    enabled: true,
    note: 'Stripe billing webhooks',
    counters: { accepted: 0, rejected: {}, bytes: 0, last_ms: null },
  })
  state.endpoints = [approved, pending]
  const { el, button, click } = await mount()

  await vi.waitFor(() => expect(el.querySelector('[data-endpoint="stripe-billing"]')).not.toBeNull())
  const ghRow = el.querySelector('[data-endpoint="github-theuth"]')!
  const stripeRow = el.querySelector('[data-endpoint="stripe-billing"]')!

  expect(ghRow.textContent).toContain('github')
  expect(ghRow.textContent).toContain('approved')
  expect(ghRow.textContent).toContain('12 accepted')
  expect(ghRow.textContent).toContain('2 rejected')
  expect(ghRow.textContent).toContain('4.0 KiB')
  expect(ghRow.querySelector('[data-endpoint-url]')?.textContent).toBe('https://events.sky.tun.zip/k7Qx2mPa9rTe4vWb')
  expect(button(ghRow, 'Approve')).toBeUndefined()

  // Pending endpoint builds full URL from receiver base + id and shows Approve.
  expect(stripeRow.textContent).toContain('stripe')
  expect(stripeRow.textContent).toContain('pending')
  expect(stripeRow.querySelector('[data-endpoint-url]')?.textContent).toBe('https://events.sky.tun.zip/Ab12Cd34Ef56Gh78')
  await click(button(stripeRow, 'Approve'))
  await vi.waitFor(() => expect(calls('events_endpoint_approve')).toEqual([['stripe-billing', SHA_B]]))

  // Enable switch calls events_endpoint_set_enabled.
  await click(button(ghRow, 'Enable github-theuth'))
  await vi.waitFor(() => expect(calls('events_endpoint_set_enabled')).toEqual([['github-theuth', false]]))
})

test('Reveal secret fetches once, renders a masked input with copy, and Hide clears it', async () => {
  const writeText = vi.fn(async () => undefined)
  Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
  state.endpoints = [makeEndpoint()]
  state.secret = { name: 'github-theuth', secret: 'events.github-theuth', value: 'whsec_test_secret_value' }

  const { el, button, click } = await mount()
  await vi.waitFor(() => expect(el.querySelector('[data-endpoint="github-theuth"]')).not.toBeNull())
  const row = el.querySelector('[data-endpoint="github-theuth"]')!

  await click(button(row, 'Reveal secret'))
  await vi.waitFor(() => expect(row.querySelector<HTMLInputElement>('[aria-label="Secret for github-theuth"]')).not.toBeNull())
  expect(calls('events_secret_reveal')).toEqual([['github-theuth']])

  const input = row.querySelector<HTMLInputElement>('[aria-label="Secret for github-theuth"]')!
  expect(input.type).toBe('password')
  expect(input.value).toBe('whsec_test_secret_value')

  await click(button(row, 'Copy secret for github-theuth'))
  expect(writeText).toHaveBeenCalledWith('whsec_test_secret_value')

  await click(button(row, 'Hide'))
  expect(row.querySelector('[aria-label="Secret for github-theuth"]')).toBeNull()
})

test('Recent events: Dry run lists matches and Replay to routine calls events_replay', async () => {
  const ev = makeEvent()
  state.endpoints = [makeEndpoint()]
  state.events = [ev]
  state.dryRun = [
    { routine: 'pr-review', outcome: 'would_fire', reason: null, target: null },
    { routine: 'release-notes', outcome: 'no_match', reason: 'action: "opened" != "published"', target: null },
  ]
  state.replay = [{ routine: 'pr-review', outcome: 'fired', reason: null, target: { Session: 'ses_2' } }]

  const { el, button, click } = await mount()
  await vi.waitFor(() => expect(el.querySelector(`[data-event="${ev.id}"]`)).not.toBeNull())
  const row = el.querySelector(`[data-event="${ev.id}"]`)!

  expect(row.textContent).toContain('pull_request')
  expect(row.textContent).toContain('deliv-abc-123')
  expect(row.textContent).toContain('dispatched')
  expect(row.textContent).toContain('pr-review: fired')

  await click(button(row, 'Dry run'))
  await vi.waitFor(() => expect(row.querySelector(`[data-dry-run="${ev.id}"]`)).not.toBeNull())
  expect(calls('events_dry_run')).toEqual([[ev.id, null]])
  expect(row.textContent).toContain('would_fire')
  expect(row.textContent).toContain('release-notes')
  expect(row.textContent).toContain('action: "opened" != "published"')

  await click(button(row, 'Replay to routine…'))
  await vi.waitFor(() => expect(row.querySelector(`[data-replay-panel="${ev.id}"]`)).not.toBeNull())
  await click(button(row.querySelector(`[data-replay-panel="${ev.id}"]`)!, 'Replay'))
  await vi.waitFor(() => expect(calls('events_replay')).toEqual([[ev.id, 'pr-review']]))
})

test('pure helpers: endpointUrl, formatBytes, approvalLabel, replayCandidates', () => {
  expect(endpointUrl({ id: 'abc', url: 'https://events.sky.tun.zip/abc' }, 'https://events.sky.tun.zip')).toBe('https://events.sky.tun.zip/abc')
  expect(endpointUrl({ id: 'abc', url: '/abc' }, 'https://events.sky.tun.zip/')).toBe('https://events.sky.tun.zip/abc')
  expect(endpointUrl({ id: 'abc', url: '/abc' }, '')).toBe('/abc')
  expect(formatBytes(0)).toBe('0 B')
  expect(formatBytes(512)).toBe('512 B')
  expect(formatBytes(1536)).toBe('1.5 KiB')
  expect(approvalLabel('changed')).toBe('changed since approval')
  expect(
    replayCandidates([
      { routine: 'b', outcome: 'no_match', reason: 'x', target: null },
      { routine: 'a', outcome: 'would_fire', reason: null, target: null },
    ]).map((m) => m.routine),
  ).toEqual(['a', 'b'])
})
