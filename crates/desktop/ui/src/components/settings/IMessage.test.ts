import './test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { ChannelState, DoctorReport, IMessageStatus } from '@/rpc/bindings/method.imessage.output'
import { useSecretRequests } from '@/store/approvals'
import {
  IMessage,
  imessageSignedIn,
  imessageState,
  isIMessageSecretRequest,
  normalizeIMessageHandle,
} from './IMessage'

let imessage: IMessageStatus
let imessageError: Error | null = null
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({
    imessage_status: async () => {
      if (imessageError) throw imessageError
      return imessage
    },
  }),
}))

afterEach(() => {
  useSecretRequests.getState().replace([])
  document.body.innerHTML = ''
  imessageError = null
})

async function render(): Promise<string> {
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const paint = () =>
    renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(IMessage) as ReactNode }))
  paint()
  for (const query of qc.getQueryCache().findAll()) await qc.fetchQuery({ ...query.options, queryKey: query.queryKey })
  return paint()
}

const healthyDoctor: DoctorReport = {
  ok: true,
  adi_provisioned: true,
  signed_in: true,
  ids_auth_cert_days: 85,
  push_cert_days: 350,
  madrid_cert_days: 88,
  default_handle: 'mailto:bot@example.com',
  summary: 'All certificates healthy',
}

const base = (state: ChannelState, overrides: Partial<IMessageStatus> = {}): IMessageStatus => ({
  state,
  apple_id_masked: null,
  self_handle: null,
  owner: null,
  allowed: [],
  threads: [],
  doctor: {
    ok: false,
    adi_provisioned: false,
    signed_in: false,
    ids_auth_cert_days: null,
    push_cert_days: null,
    madrid_cert_days: null,
    default_handle: null,
    summary: 'Not provisioned',
  },
  baa_signer: null,
  sent_count: 0,
  received_count: 0,
  ...overrides,
})

test('imessageState: distinct phrase for every ChannelState phase', () => {
  const cases: [ChannelState, string][] = [
    [{ phase: 'unconfigured' }, 'Not signed in — press Sign in with Apple ID'],
    [{ phase: 'awaiting_two_factor', apple_id: 'alice@example.com' }, 'Waiting for 6-digit 2FA code (alice@example.com)'],
    [
      { phase: 'needs_registration', apple_id: 'alice@example.com', handles: ['mailto:alice@example.com'] },
      'Signed in (alice@example.com) — device registration (BAA) required',
    ],
    [{ phase: 'connecting' }, 'Connecting to Apple APNs…'],
    [{ phase: 'connected', handle: 'mailto:bot@example.com' }, 'connected as mailto:bot@example.com'],
    [{ phase: 'disconnected', retry_in_secs: 15, reason: 'eof' }, 'disconnected (eof), retrying in 15s'],
    [{ phase: 'blocked', reason: 'Apple blocked (6005/6009)' }, 'blocked by Apple: Apple blocked (6005/6009)'],
    [{ phase: 'error', message: 'bad credentials' }, 'error: bad credentials'],
    [{ phase: 'daemon_only' }, 'daemon only (run t --headless)'],
  ]
  for (const [state, phrase] of cases) expect(imessageState(base(state))).toBe(phrase)
})

test('normalizeIMessageHandle: normalizes emails and E.164 phones, rejects invalid strings', () => {
  expect(normalizeIMessageHandle('Alice@Example.COM')).toBe('mailto:alice@example.com')
  expect(normalizeIMessageHandle('mailto:Bob@Example.com')).toBe('mailto:bob@example.com')
  expect(normalizeIMessageHandle('+1 (555) 123-4567')).toBe('tel:+15551234567')
  expect(normalizeIMessageHandle('tel:+447700900123')).toBe('tel:+447700900123')
  expect(normalizeIMessageHandle('15551234567')).toBe('tel:+15551234567')
  expect(normalizeIMessageHandle('')).toBeNull()
  expect(normalizeIMessageHandle('not-a-handle')).toBeNull()
  expect(normalizeIMessageHandle('bad @email.com')).toBeNull()
  expect(normalizeIMessageHandle('+123')).toBeNull()
})

test('isIMessageSecretRequest: matches imessage.* names and fields only', () => {
  expect(isIMessageSecretRequest({ name: 'imessage.apple_id', fields: [] })).toBe(true)
  expect(isIMessageSecretRequest({ name: '', fields: [{ name: 'imessage.twofa', label: '2FA', masked: true, current: null }] })).toBe(true)
  expect(isIMessageSecretRequest({ name: 'telegram_bot', fields: [{ name: 'telegram_bot', label: 'Token', masked: true, current: null }] })).toBe(false)
})

test('imessageSignedIn: false for unconfigured/daemon_only, true for active/pending/blocked', () => {
  expect(imessageSignedIn(base({ phase: 'unconfigured' }))).toBe(false)
  expect(imessageSignedIn(base({ phase: 'daemon_only' }))).toBe(false)
  expect(imessageSignedIn(base({ phase: 'awaiting_two_factor', apple_id: 'a@b.com' }))).toBe(true)
  expect(imessageSignedIn(base({ phase: 'needs_registration', apple_id: 'a@b.com', handles: [] }))).toBe(true)
  expect(imessageSignedIn(base({ phase: 'connected', handle: 'mailto:a@b.com' }))).toBe(true)
  expect(imessageSignedIn(base({ phase: 'blocked', reason: '6005' }))).toBe(true)
})

test('card: unconfigured shows Sign in button, no Sign out, and never renders a password input', async () => {
  imessage = base({ phase: 'unconfigured' })
  const html = await render()
  expect(html).toContain('iMessage')
  expect(html).toContain('Sign in with Apple ID')
  expect(html).not.toContain('Sign out')
  expect(html).not.toContain('type="password"')
})

test('card: awaiting_two_factor shows Enter 2FA code and Sign out', async () => {
  imessage = base({ phase: 'awaiting_two_factor', apple_id: 'alice@example.com' }, { apple_id_masked: 'a***@example.com' })
  const html = await render()
  expect(html).toContain('Enter 2FA code')
  expect(html).toContain('Sign out')
  expect(html).toContain('a***@example.com')
  expect(html).not.toContain('type="password"')
})

test('card: needs_registration shows Register device (BAA) and Registration handle input', async () => {
  imessage = base(
    { phase: 'needs_registration', apple_id: 'alice@example.com', handles: ['mailto:alice@example.com'] },
    { apple_id_masked: 'a***@example.com', baa_signer: 'https://baa.internal/sign' },
  )
  const html = await render()
  expect(html).toContain('Register device (BAA)')
  expect(html).toContain('Registration handle')
  expect(html).toContain('https://baa.internal/sign')
  expect(html).toContain('Sign out')
})

test('card: connected shows Verify, Sign out, cert health, owner, allowed handles, and counts', async () => {
  imessage = base(
    { phase: 'connected', handle: 'mailto:bot@example.com' },
    {
      apple_id_masked: 'b***@example.com',
      self_handle: 'mailto:bot@example.com',
      owner: 'mailto:owner@example.com',
      allowed: ['tel:+15551234567'],
      doctor: healthyDoctor,
      sent_count: 12,
      received_count: 34,
      threads: [{ chat_id: 'tel:+15551234567', session: 's1', chat_kind: 'dm', updated_ms: 1 }],
    },
  )
  const html = await render()
  expect(html).toContain('b***@example.com · connected as mailto:bot@example.com')
  expect(html).toContain('Verify')
  expect(html).toContain('Sign out')
  expect(html).toContain('IDS auth 85d · Push 350d · Madrid 88d')
  expect(html).toContain('12 sent · 34 recv · 1 threads')
  expect(html).toContain('mailto:owner@example.com')
  expect(html).toContain('Remove tel:+15551234567')
  expect(html).not.toContain('type="password"')
})

test('card: blocked (6005/6009) renders alert banner and Sign out, never Sign in / Register / Verify', async () => {
  imessage = base({
    phase: 'blocked',
    reason: 'Apple blocked iMessage activation (6005/6009). Stop retrying and request reinstatement at https://apple.co/IMFT-mac',
  })
  const html = await render()
  expect(html).toContain('role="alert"')
  expect(html).toContain('https://apple.co/IMFT-mac')
  expect(html).toContain('Sign out')
  expect(html).not.toContain('Sign in with Apple ID')
  expect(html).not.toContain('Register device (BAA)')
  expect(html).not.toContain('>Verify<')
})

test('card: pending imessage.* SecretRequestCard renders inline in the tab', async () => {
  imessage = base({ phase: 'unconfigured' })
  useSecretRequests.getState().replace([
    {
      type: 'SecretRequested',
      id: 'req-imsg-1',
      session: 'sess-setup',
      name: 'imessage.apple_id',
      note: 'Apple ID',
      current: null,
      title: 'Sign in to iMessage (Apple ID)',
      fields: [
        { name: 'imessage.apple_id', label: 'Apple ID', masked: false, current: null },
        { name: 'imessage.password', label: 'Password', masked: true, current: null },
      ],
      expires: '5m',
    },
  ])
  const host = document.createElement('div')
  document.body.appendChild(host)
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const root = createRoot(host)
  await act(async () => {
    root.render(createElement(QueryClientProvider, { client: qc, children: createElement(IMessage) as ReactNode }))
  })
  const html = host.innerHTML
  await act(async () => {
    root.unmount()
  })
  expect(html).toContain('Pending credential requests')
  expect(html).toContain('Sign in to iMessage (Apple ID)')
})

test('card: failing imessage_status renders error and Retry button', async () => {
  imessageError = new Error('imessage actor is not running')
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false, retryOnMount: false } } })
  const paint = () =>
    renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(IMessage) as ReactNode }))
  paint()
  for (const query of qc.getQueryCache().findAll()) await qc.fetchQuery({ ...query.options, queryKey: query.queryKey }).catch(() => undefined)
  const html = paint()
  expect(html).toContain('status unavailable: imessage actor is not running')
  expect(html).toMatch(/<button[^>]*>Retry</)
})
