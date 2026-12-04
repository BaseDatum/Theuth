import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { WhatsAppEvent, WhatsAppStatus } from "@/rpc/bindings/method.whatsapp.output"
import { DEFAULT_WHATSAPP_DEVICE_NAME, WhatsApp, whatsappDeviceName, whatsappState } from './WhatsApp'

let whatsapp: WhatsAppStatus
let whatsappError: Error | null = null
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({
    whatsapp_status: async () => {
      if (whatsappError) throw whatsappError
      return whatsapp
    },
  }),
}))

async function render(): Promise<string> {
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const paint = () => renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(WhatsApp) as ReactNode }))
  paint()
  for (const query of qc.getQueryCache().findAll()) await qc.fetchQuery({ ...query.options, queryKey: query.queryKey })
  return paint()
}

const base = (
  state: WhatsAppEvent | null,
  registered = false,
  number: string | null = null,
  device_name = DEFAULT_WHATSAPP_DEVICE_NAME,
): WhatsAppStatus => ({
  state,
  registered,
  number,
  device_name,
  owner: '',
  allowed: [],
  threads: [],
})

test('whatsappState: one phrase per variant and fallback when state is null', () => {
  const cases: [WhatsAppEvent, string][] = [
    [{ type: 'LinkUrl', url: '2@ref,noise,id,adv', expires_at_ms: 0 }, 'waiting for the link'],
    [{ type: 'Linked', number: '+15551234567' }, 'linked as +15551234567'],
    [{ type: 'Connected' }, 'connected'],
    [{ type: 'Disconnected', retry_in_secs: 15 }, 'disconnected, retrying in 15s'],
    [{ type: 'Unlinked' }, 'unlinked'],
    [{ type: 'DaemonOnly' }, 'daemon only'],
  ]
  for (const [state, phrase] of cases) expect(whatsappState(base(state))).toBe(phrase)
  expect(whatsappState(base(null, false))).toBe('not linked')
  expect(whatsappState(base(null, true))).toBe('registered')
})

test('whatsappDeviceName: defaults to "theuth" and honours device_name when present', () => {
  expect(whatsappDeviceName(base(null))).toBe(DEFAULT_WHATSAPP_DEVICE_NAME)
  expect(whatsappDeviceName(base(null, false, null, 'work-mac'))).toBe('work-mac')
  expect(whatsappDeviceName(base(null, false, null, '   '))).toBe('theuth')
})

test('card: unlinked account shows "not linked", device name "theuth", Link button, and no QR block', async () => {
  whatsapp = base(null, false, null)
  const html = await render()
  expect(html).toContain('WhatsApp')
  expect(html).toContain('not linked')
  expect(html).toContain('>theuth<')
  expect(html).toMatch(/<button[^>]*>Link</)
  expect(html).not.toContain('Link this device')
  expect(html).not.toContain('Unlink')
})

test('card: LinkUrl state renders QR, payload, device name, and Copy link button', async () => {
  const qr = '2@mockref,noiseKey,identityKey,advSecret'
  whatsapp = base({ type: 'LinkUrl', url: qr, expires_at_ms: Date.now() + 60_000 }, false, null)
  const html = await render()
  expect(html).toContain('waiting for the link')
  expect(html).toContain('Link this device')
  expect(html).toContain('appears as theuth')
  expect(html).toContain('<svg')
  expect(html).toContain(qr)
  expect(html).toContain('aria-label="Copy link"')
})

test('card: linked and connected account shows number, Unlink button, owner, and allowlist', async () => {
  whatsapp = {
    ...base({ type: 'Connected' }, true, '+15551234567'),
    owner: '+15551234567',
    allowed: ['+15559876543', '+447700900123'],
  }
  const html = await render()
  expect(html).toContain('+15551234567 · connected')
  expect(html).toMatch(/<button[^>]*>Unlink</)
  expect(html).not.toContain('Link this device')
  expect(html).toContain('>theuth<')
  expect(html).toContain('>+15551234567<')
  for (const num of ['+15559876543', '+447700900123']) expect(html).toContain(`Remove ${num}`)
})

test('card: while whatsapp_status is pending the section shows "loading…"', () => {
  whatsapp = base(null)
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const html = renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(WhatsApp) as ReactNode }))
  expect(html).toContain('WhatsApp')
  expect(html).toContain('loading…')
})

test('card: a failing whatsapp_status renders the error and a Retry button', async () => {
  whatsappError = new Error('whatsapp actor is not running')
  try {
    const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false, retryOnMount: false } } })
    const paint = () => renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(WhatsApp) as ReactNode }))
    paint()
    for (const query of qc.getQueryCache().findAll()) await qc.fetchQuery({ ...query.options, queryKey: query.queryKey }).catch(() => undefined)
    const html = paint()
    expect(html).toContain('status unavailable: whatsapp actor is not running')
    expect(html).toMatch(/<button[^>]*>Retry</)
  } finally {
    whatsappError = null
  }
})
