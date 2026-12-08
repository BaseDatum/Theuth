import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { SignalEvent, SignalStatus } from "@/rpc/bindings/method.signal.output"
import { Signal, signalLinked, signalState } from './Signal'

let signal: SignalStatus
let signalError: Error | null = null
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({
    signal_status: async () => {
      if (signalError) throw signalError
      return signal
    },
  }),
}))

async function render(): Promise<string> {
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const paint = () => renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(Signal) as ReactNode }))
  paint()
  for (const query of qc.getQueryCache().findAll()) await qc.fetchQuery({ ...query.options, queryKey: query.queryKey })
  return paint()
}

const base = (
  state: SignalEvent | null,
  registered = false,
  number: string | null = null,
): SignalStatus => ({
  state,
  registered,
  number,
  owner: '',
  allowed: [],
  threads: [],
})

const qrUrl = 'sgnl://linkdevice?uuid=mock-uuid&pub_key=mock-key'
const qrUrlHtml = qrUrl.replaceAll('&', '&amp;')
const linkUrlState = (): SignalEvent => ({ type: 'LinkUrl', url: qrUrl, expires_at_ms: Date.now() + 60_000 })

test('signalState: one phrase per variant and fallback when state is null', () => {
  const cases: [SignalEvent, string][] = [
    [{ type: 'LinkUrl', url: qrUrl, expires_at_ms: 0 }, 'waiting for the link'],
    [{ type: 'Linked', number: '+15551234567' }, 'linked as +15551234567'],
    [{ type: 'Connected' }, 'connected'],
    [{ type: 'Disconnected', retry_in_secs: 15 }, 'disconnected, retrying in 15s'],
    [{ type: 'Unlinked' }, 'unlinked'],
    [{ type: 'DaemonOnly' }, 'daemon only'],
    [{ type: 'NotLinked' }, 'Not linked — press Link'],
    [{ type: 'LinkExpired' }, 'Code expired — press Link for a new one'],
  ]
  for (const [state, phrase] of cases) expect(signalState(base(state))).toBe(phrase)
  expect(signalState(base(null, false))).toBe('not linked')
  expect(signalState(base(null, true))).toBe('registered')
})

test('card: unlinked account shows "not linked", Link button, and no QR block', async () => {
  signal = base(null, false, null)
  const html = await render()
  expect(html).toContain('Signal')
  expect(html).toContain('not linked')
  expect(html).toMatch(/<button[^>]*>Link</)
  expect(html).not.toContain('Link this device')
  expect(html).not.toContain('Unlink')
})

test('card: registered:true with LinkUrl state (stale engine) shows the QR and Link, not Unlink', async () => {
  signal = base(linkUrlState(), true, null)
  const html = await render()
  expect(html).toContain('waiting for the link')
  expect(html).toContain('Link this device')
  expect(html).toContain('<svg')
  expect(html).toContain(qrUrlHtml)
  expect(html).toContain('aria-label="Copy link"')
  expect(html).toMatch(/<button[^>]*>Link</)
  expect(html).not.toContain('Unlink')
})

test('card: registered:false with LinkUrl state shows the QR and Link, not Unlink', async () => {
  signal = base(linkUrlState(), false, null)
  const html = await render()
  expect(html).toContain('Link this device')
  expect(html).toContain('<svg')
  expect(html).toContain(qrUrlHtml)
  expect(html).toMatch(/<button[^>]*>Link</)
  expect(html).not.toContain('Unlink')
})

test('card: Linked and Connected states (registered:true) show Unlink and no QR', async () => {
  for (const state of [{ type: 'Linked', number: '+15551234567' }, { type: 'Connected' }] as SignalEvent[]) {
    signal = base(state, true, '+15551234567')
    const html = await render()
    expect(html).toMatch(/<button[^>]*>Unlink</)
    expect(html).not.toMatch(/<button[^>]*>Link</)
    expect(html).not.toContain('Link this device')
    expect(html).not.toContain('<svg')
  }
})

test('card: Disconnected with registered:true stays linked: Unlink shown, no Link, no QR', async () => {
  signal = base({ type: 'Disconnected', retry_in_secs: 5 }, true, '+15551234567')
  const html = await render()
  expect(html).toMatch(/<button[^>]*>Unlink</)
  expect(html).not.toMatch(/<button[^>]*>Link</)
  expect(html).not.toContain('Link this device')
  expect(html).not.toContain('<svg')
})

test('card: Disconnected with registered:false shows Link, not Unlink', async () => {
  signal = base({ type: 'Disconnected', retry_in_secs: 5 }, false, null)
  const html = await render()
  expect(html).toMatch(/<button[^>]*>Link</)
  expect(html).not.toContain('Unlink')
})

test('card: Unlinked with registered:true (stale engine) shows Link, not Unlink', async () => {
  signal = base({ type: 'Unlinked' }, true, null)
  const html = await render()
  expect(html).toMatch(/<button[^>]*>Link</)
  expect(html).not.toContain('Unlink')
})

test('signalLinked: LinkUrl/Unlinked/NotLinked/LinkExpired override registered; Linked/Connected are linked; the rest follow registered', () => {
  const fixed: [SignalEvent, boolean][] = [
    [{ type: 'LinkUrl', url: qrUrl, expires_at_ms: 0 }, false],
    [{ type: 'Linked', number: '+15551234567' }, true],
    [{ type: 'Connected' }, true],
    [{ type: 'Unlinked' }, false],
    [{ type: 'NotLinked' }, false],
    [{ type: 'LinkExpired' }, false],
  ]
  for (const [state, linked] of fixed) {
    expect(signalLinked(base(state, true))).toBe(linked)
    expect(signalLinked(base(state, false))).toBe(linked)
  }
  const follow: (SignalEvent | null)[] = [{ type: 'Disconnected', retry_in_secs: 5 }, { type: 'DaemonOnly' }, null]
  for (const state of follow) {
    expect(signalLinked(base(state, true))).toBe(true)
    expect(signalLinked(base(state, false))).toBe(false)
  }
})

test('card: NotLinked and LinkExpired show their phrase and the Link button, no Unlink, no QR', async () => {
  const cases: [SignalEvent, string][] = [
    [{ type: 'NotLinked' }, 'Not linked — press Link'],
    [{ type: 'LinkExpired' }, 'Code expired — press Link for a new one'],
  ]
  for (const [state, phrase] of cases)
    for (const registered of [false, true]) {
      signal = base(state, registered, null)
      const html = await render()
      expect(html).toContain(phrase)
      expect(html).toMatch(/<button[^>]*>Link</)
      expect(html).not.toContain('Unlink')
      expect(html).not.toContain('Link this device')
      expect(html).not.toContain('<svg')
    }
})
