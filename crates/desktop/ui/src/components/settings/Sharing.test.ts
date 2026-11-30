import './test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { notify as toast } from '@/lib/notify'
import { afterEach, expect, test, vi } from 'vitest'
import { isNotOnEngine, namesApi, NotOnEngine } from '@/components/public-share/wire'
import { makeApi } from '@/rpc/bindings/client'
import { RpcError } from '@/rpc/client'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { usePublicShares } from '@/store/public-shares'
import { ApprovalsOffWarning, availabilityText, CertificatesSection, certText, d22Text, DomainsTab, edgeModeOf, EdgeSection, edgeSummaryText, edgeTicketProblem, heldStateText, MachinesSection, MeshIdRow, NameSection, nameProblem, publishArgs, SharingTab, TermsSection } from './Sharing'

vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), success: vi.fn(), warning: vi.fn(), message: vi.fn() }) }))

const warning = (sharing: boolean, approvals: boolean | null) => renderToStaticMarkup(h(ApprovalsOffWarning, { sharing, approvals }))

test('Settings › Sharing warns when sharing is on and tools.approvals is off, only then', () => {
  expect(warning(true, false)).toContain('Approvals are off. Publishing still asks you, but other tools run without asking.')
  expect(warning(true, true)).toBe('')
  expect(warning(false, false)).toBe('')
  // Not loaded yet: no warning rather than a false one.
  expect(warning(true, null)).toBe('')
})

test('the publish form: a number is a port, anything else a folder; password access on request', () => {
  expect(publishArgs(' 5173 ', '8h', false)).toEqual({ source: { port: 5173 }, expiry: '8h', access: 'public' })
  expect(publishArgs('/srv/site', '1h', true)).toEqual({ source: { dir: '/srv/site' }, expiry: '1h', access: 'password' })
  expect(publishArgs('  ', '8h', false)).toBeNull()
})

test('§5.2 name rule, before asking the edge', () => {
  expect(nameProblem('sky')).toBeNull()
  expect(nameProblem('my-app-2')).toBeNull()
  expect(nameProblem('ab')).toBe('At least 3 characters')
  expect(nameProblem('a'.repeat(33))).toBe('At most 32 characters')
  expect(nameProblem('Sky')).toBe('Only a–z, 0–9 and -')
  expect(nameProblem('-sky')).toBe('No - at the start or end')
  expect(nameProblem('xn--abc')).toBe('No xn-- names')
  expect(nameProblem('admin')).toBe('Reserved by the edge')
  expect(nameProblem('constructor')).toBeNull()
})

test('§5.2 availability: free, taken, and a cooldown with the date it ends', () => {
  const now = Date.UTC(2026, 10, 23)
  expect(availabilityText('sky.tun.zip', { available: true, reason: null, reclaim_after_ms: null }, now)).toEqual({ ok: true, text: 'sky.tun.zip is free' })
  expect(availabilityText('sky.tun.zip', { available: false, reason: 'name_taken', reclaim_after_ms: null }, now)).toEqual({ ok: false, text: 'sky.tun.zip is taken' })
  const until = Date.UTC(2026, 11, 20)
  const cool = availabilityText('sky.tun.zip', { available: false, reason: 'cooldown', reclaim_after_ms: until }, now)
  expect(cool.ok).toBe(false)
  expect(cool.text).toContain(`free again on ${new Date(until).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' })}`)
  // An edge that does not send `reclaim_after_ms`.
  expect(availabilityText('sky', { available: false, reason: 'cooldown', reclaim_after_ms: null }, now).text).toBe('sky was released recently and is cooling down')
})

test('D22 names the hub', () => {
  expect(d22Text('tun.zip', { self: 'e1', hub: 'e2', names: { e1: 'MacBook', e2: 'Studio' } })).toBe(
    'When a machine is removed from your mesh, the hub (Studio) contacts tun.zip to revoke it there, even if sharing is off on the hub.',
  )
  expect(d22Text('tun.zip', null)).toContain('the hub contacts tun.zip')
})

let root: Root | undefined
afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  document.body.innerHTML = ''
  usePublicShares.getState().reset()
  useConnection.setState({ client: null, api: null, discovery: disconnected() })
})

async function mount(el: Parameters<typeof h>[0]) {
  const div = document.createElement('div')
  document.body.append(div)
  root = createRoot(div)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, h(el as never))))
}

/** A client answering `share_names_*` from `answer` behind the generated `Api`; anything else is -32601 like an engine
 * without the method. */
function client(answer: Record<string, (params: unknown[]) => unknown>) {
  const calls: [string, unknown[]][] = []
  const c = {
    call: async (method: string, params: unknown[]) => {
      calls.push([method, params])
      const f = answer[method]
      if (!f) throw new RpcError(-32601, 'Method not found')
      return f(params)
    },
  }
  useConnection.setState({ client: c as never, api: makeApi(c as never) })
  return calls
}

const text = () => document.body.textContent ?? ''
const button = (label: string) => [...document.querySelectorAll('button')].find((b) => b.textContent === label)

test('M2 names on an engine without the methods: "not available on this engine", not an error', async () => {
  client({})
  await mount(NameSection)
  await vi.waitFor(() => expect(text()).toContain('Your names: not available on this engine.'))
})

test('M2 names: the list, primary badge and state; Release asks once more, then calls share_names_release', async () => {
  const calls = client({
    share_names_list: () => [
      { name: 'sky', domain: 'tun.zip', kind: 'reserved', primary: true, state: 'valid' },
      { name: 'k3x7qa', domain: 'tun.zip', kind: 'random', primary: false, state: 'queued', queue_position: 3, queue_eta_s: 86_400 },
    ],
    share_names_release: () => null,
  })
  await mount(NameSection)
  await vi.waitFor(() => expect(text()).toContain('sky.tun.zipprimary'))
  expect(text()).toContain('Reserved · Ready')
  expect(text()).toContain('Random · Waiting for a certificate slot — position 3, about 24 h')

  const sky = document.querySelector('[data-held-name="sky"]')!
  await act(async () => [...sky.querySelectorAll('button')].find((b) => b.textContent === 'Release')!.click())
  expect(calls.some(([m]) => m === 'share_names_release')).toBe(false)
  expect(sky.textContent).toContain('Its shares stop on every machine')
  const confirm = [...sky.querySelectorAll<HTMLButtonElement>('[role="alert"] button')].find((b) => b.textContent === 'Release')!
  await act(async () => confirm.click())
  expect(calls.filter(([m]) => m === 'share_names_release')).toEqual([['share_names_release', ['sky']]])
})

test('M2 names: an action the engine lacks says so on its row', async () => {
  client({ share_names_list: () => [{ name: 'k3x7qa', domain: 'tun.zip', kind: 'random', primary: false, state: 'valid' }] })
  await mount(NameSection)
  await vi.waitFor(() => expect(button('Make primary')).toBeDefined())
  await act(async () => button('Make primary')!.click())
  await vi.waitFor(() => expect(text()).toContain('Not available on this engine.'))
})

test('M2 machines: every machine of the mesh with what it serves; the hub marked', async () => {
  usePublicShares.getState().setMachines({ self: 'e1', hub: 'e2', names: { e1: 'MacBook', e2: 'Studio', e3: 'Pi' } })
  const share = (id: string, engine: string, host: string, path = '/') =>
    ({ id, engine, host, path, state: 'live', url: `https://${host}${path}`, created_ms: 1 }) as never
  usePublicShares.getState().replace([share('a', 'e1', 'app.sky.tun.zip'), share('b', 'e2', 'sky.tun.zip', '/docs'), share('c', 'e2', 'api2.sky.tun.zip')])
  await mount(MachinesSection)
  const rows = text()
  expect(rows).toContain('MacBook (this machine)Serves app.sky.tun.zip')
  expect(rows).toContain('StudiohubServes api2.sky.tun.zip, sky.tun.zip/docs')
  expect(rows).toContain('PiNothing public')
})

test('213: Public shares keeps the switch, live shares and history; Domains holds the edge, terms, names, machines and certificates', async () => {
  client({
    share_settings_get: () => ({ enabled: true, edge: 'default', configured: true, mesh_id: null }),
    share_names_list: () => [],
    share_terms_get: () => ({ ...TERMS, accepted: false }),
  })
  const methods = ['share_settings_get', 'share_list', 'share_settings_set'].map((name) => ({ name, params: [], result: { schema: {} } }))
  useConnection.setState({ discovery: { phase: 'ready', capabilities: null, unavailable: new Set(), document: { methods, 'x-theuth': { events: [], subscriptions: [] } } as never } })
  usePublicShares.getState().setStatus({ domain: 'tun.zip', state: { state: 'attached' }, clock_off_ms: null } as never)
  await mount(SharingTab)
  await vi.waitFor(() => expect(text()).toContain('Allow public sharing on this machine'))
  for (const s of ['Live shares', 'History (30 days)', 'What the edge sees']) expect(text()).toContain(s)
  for (const s of ['Terms', 'Read revision', 'Your name', 'Machines', 'Certificates', 'tun.zip · Connected']) expect(text()).not.toContain(s)
  expect(button('Accept')).toBeUndefined()
  await act(async () => root?.unmount())
  document.body.innerHTML = ''
  await mount(DomainsTab)
  await vi.waitFor(() => expect(text()).toContain('Read revision 2026-11-23'))
  expect(text()).toContain('tun.zip · Connected')
  const headings = [...document.querySelectorAll('h3')].map((el) => el.textContent)
  expect(headings).toEqual(['Edge', 'Terms', 'Your name', 'Certificates'])
  expect(button('Accept')).toBeDefined()
  expect(text()).not.toContain('Allow public sharing on this machine')
})

const heldName = (over: Record<string, unknown>) =>
  ({ name: 'sky', domain: 'tun.zip', edge: 'e', kind: 'reserved', primary: true, state: null, queue_position: null, queue_eta_s: null, transfer_to: null, transfer_until_ms: null, cert_not_after_ms: null, ...over }) as never

test('a held name never seen in a welcome is unknown, not "no certificate"', () => {
  expect(heldStateText(heldName({ state: null }))).toBe('Certificate state unknown — edge not contacted')
  expect(heldStateText(heldName({ state: undefined }))).toBe('Certificate state unknown — edge not contacted')
  expect(heldStateText(heldName({ state: 'valid' }))).toBe('Ready')
  expect(heldStateText(heldName({ state: 'allocated' }))).toBe('Getting a certificate…')
  expect(heldStateText(heldName({ state: 'none' }))).toBe('No certificate yet')
  const notAfter = Date.UTC(2027, 1, 20, 12)
  expect(certText(heldName({ state: 'valid', cert_not_after_ms: notAfter }))).toBe(`Ready · certificate until ${new Date(notAfter).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' })}`)
})

test('Certificates: one row per held name with both hosts; pending shares still say they wait', async () => {
  client({ share_names_list: () => [heldName({ state: 'queued', queue_position: 2 }), heldName({ name: 'old', state: 'released' })] })
  await mount(() => h(CertificatesSection, { pending: true }))
  await vi.waitFor(() => expect(text()).toContain('sky.tun.zip · *.sky.tun.zip'))
  expect(text()).toContain('Waiting for a certificate slot — position 2')
  expect(text()).toContain('pending shares go live by themselves')
  expect(text()).not.toContain('old.tun.zip')
})

test('Domains: the edge not contacted, names the engine could not read are unknown; names it read show their state and expiry', async () => {
  const notAfter = Date.UTC(2027, 1, 20, 12)
  client({
    share_settings_get: () => ({ enabled: true, edge: 'default', configured: true, mesh_id: null }),
    share_names_list: () => [heldName({}), heldName({ name: 'fog', state: 'valid', cert_not_after_ms: notAfter })],
  })
  const methods = ['share_settings_get', 'share_list', 'share_settings_set'].map((name) => ({ name, params: [], result: { schema: {} } }))
  useConnection.setState({ discovery: { phase: 'ready', capabilities: null, unavailable: new Set(), document: { methods, 'x-theuth': { events: [], subscriptions: [] } } as never } })
  await mount(DomainsTab)
  await vi.waitFor(() => expect(text()).toContain('fog.tun.zip · *.fog.tun.zip'))
  expect(text()).toContain('Not contacted yet')
  expect(text()).toContain('Reserved · Certificate state unknown — edge not contacted')
  expect(text()).toContain('Ready · certificate until')
  expect(text()).not.toContain('No certificate yet')
})

test('M2 namesApi: typed calls with the generated shapes; a missing method is NotOnEngine', async () => {
  const calls = client({
    share_names_check: () => ({ available: false, reason: 'cooldown', reclaim_after_ms: 1_800_000_000_000 }),
    share_names_release: ([name]) => ({ name, reclaim_after_ms: 1_800_000_000_000 }),
    share_names_transfer: () => 1_790_000_000_000,
    share_names_rotate: () => 2,
  })
  expect(await namesApi.check('sky')).toEqual({ available: false, reason: 'cooldown', reclaim_after_ms: 1_800_000_000_000 })
  expect(await namesApi.release('sky')).toEqual({ name: 'sky', reclaim_after_ms: 1_800_000_000_000 })
  expect(await namesApi.transfer('sky', 'mesh-abc')).toBe(1_790_000_000_000)
  expect(await namesApi.rotate('sky')).toBe(2)
  expect(calls).toEqual([
    ['share_names_check', ['sky']],
    ['share_names_release', ['sky']],
    ['share_names_transfer', ['sky', 'mesh-abc']],
    ['share_names_rotate', ['sky']],
  ])
  const missing = await namesApi.primary('sky').catch((e: unknown) => e)
  expect(missing).toBeInstanceOf(NotOnEngine)
  expect(missing instanceof NotOnEngine && missing.method).toBe('share_names_primary')
  // Not connected: a plain error, not "not available on this engine".
  useConnection.setState({ client: null, api: null })
  const offline = await namesApi.list().catch((e: unknown) => e)
  expect(isNotOnEngine(offline)).toBe(false)
})

test('D20 mesh id: shown with a copy button for receiving a transfer; hidden while the engine has none', async () => {
  expect(renderToStaticMarkup(h(MeshIdRow, { meshId: null }))).toBe('')
  const writeText = vi.fn(async () => undefined)
  Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
  client({ share_names_list: () => [] })
  await mount(() => h(NameSection, { meshId: 'z6mkmesh0123456789' }))
  expect(text()).toContain('Your mesh id')
  expect(text()).toContain('Give this to the other mesh to receive a transfer.')
  expect(document.querySelector('[data-mesh-id]')?.textContent).toBe('z6mkmesh0123456789')
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Copy mesh id"]')!.click())
  expect(writeText).toHaveBeenCalledWith('z6mkmesh0123456789')
})

test('D20 mesh id: NameSection without one shows no mesh id row', async () => {
  client({ share_names_list: () => [] })
  await mount(NameSection)
  await vi.waitFor(() => expect(text()).toContain('No name yet.'))
  expect(text()).not.toContain('Your mesh id')
})

const TERMS = { edge: 'z6mkedge', domain: 'tun.zip', url: 'https://tun.zip/terms', rev: '2026-11-23' }

test('TERMS-FIRST: the Terms row shows the edge’s terms before any publish; Accept sends the edge id and revision', async () => {
  let accepted = false
  const calls = client({
    share_terms_get: () => ({ ...TERMS, accepted }),
    share_terms_accept: () => {
      accepted = true
      return null
    },
  })
  await mount(() => h(TermsSection, { enabled: true }))
  await vi.waitFor(() => expect(text()).toContain('Read revision 2026-11-23'))
  expect(button('Accept')!.disabled).toBe(true)
  await act(async () => document.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click())
  await act(async () => button('Accept')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-terms-accepted]')?.textContent).toBe('Accepted revision 2026-11-23'))
  expect(calls.filter(([m]) => m === 'share_terms_accept')).toEqual([['share_terms_accept', ['z6mkedge', '2026-11-23']]])
  expect(button('Accept')).toBeUndefined()
})

test('TERMS-FIRST: sharing off asks nothing of the edge; an engine without share_terms_get keeps the first-publish text', async () => {
  const calls = client({})
  await mount(() => h(TermsSection, { enabled: false }))
  expect(text()).toContain('Turn public sharing on to see the edge’s terms.')
  expect(calls).toEqual([])
  await act(async () => root?.unmount())
  document.body.innerHTML = ''
  await mount(() => h(TermsSection, { enabled: true }))
  await vi.waitFor(() => expect(text()).toContain('The edge asks for its terms on the first publish'))
})

/** Types `value` into the reserve field the way React sees it. */
async function typeName(value: string) {
  const input = document.querySelector<HTMLInputElement>('[aria-label="Name"]')!
  const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
  await act(async () => {
    set.call(input, value)
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
}

/** Reserve `sky` in NameSection against an engine whose `share_names_reserve` throws `message`. */
async function reserveRefused(message: string) {
  vi.mocked(toast.error).mockClear()
  client({
    share_names_list: () => [],
    share_names_check: () => ({ available: true, reason: null, reclaim_after_ms: null }),
    share_names_reserve: () => {
      throw new RpcError(-32000, message)
    },
  })
  await mount(NameSection)
  await typeName('sky')
  await vi.waitFor(() => expect(button('Reserve')!.disabled).toBe(false))
  await act(async () => button('Reserve')!.click())
}

test('TERMS-FIRST: a reserve refused for terms opens the Accept step and shows inline feedback', async () => {
  await reserveRefused('accept the terms of tun.zip first (https://tun.zip/terms, revision 2026-11-23): Settings › Sharing or the first-run card')
  await vi.waitFor(() => expect(toast.error).toHaveBeenCalledWith('Accept the terms of tun.zip first: Settings › Sharing › Domains › Terms'))
  expect(usePublicShares.getState().terms).toEqual({ edge: 'tun.zip', url: 'https://tun.zip/terms', rev: '2026-11-23' })
  await vi.waitFor(() => expect(document.querySelector('[data-reserve-error]')?.textContent).toBe('Accept the terms of tun.zip above before reserving a name.'))
})

test('TERMS-FIRST: a raw edge terms_required maps to the same plain toast and inline feedback, never the raw code', async () => {
  usePublicShares.getState().setStatus({ domain: 'tun.zip', state: { state: 'attached' } } as never)
  await reserveRefused('edge answered 403: terms_required')
  await vi.waitFor(() => expect(toast.error).toHaveBeenCalledWith('Accept the terms of tun.zip first: Settings › Sharing › Domains › Terms'))
  expect(vi.mocked(toast.error).mock.calls.flat().join(' ')).not.toContain('terms_required')
  await vi.waitFor(() => expect(document.querySelector('[data-reserve-error]')?.textContent).toBe('Accept the terms of tun.zip above before reserving a name.'))
  expect(text()).not.toContain('terms_required')
})

test('Domains: unaccepted terms are visible before reserving, a reserve attempt shows an inline alert, and Accept in place clears it', async () => {
  let accepted = false
  const calls = client({
    share_settings_get: () => ({ enabled: true, edge: 'default', configured: true, mesh_id: null }),
    share_terms_get: () => ({ ...TERMS, accepted }),
    share_terms_accept: () => {
      accepted = true
      return null
    },
    share_names_list: () => [],
    share_names_check: () => ({ available: true, reason: null, reclaim_after_ms: null }),
    share_names_reserve: () => {
      if (!accepted) throw new RpcError(-32000, 'accept the terms of tun.zip first (https://tun.zip/terms, revision 2026-11-23): Settings › Sharing or the first-run card')
      return heldName({ name: 'sky', state: 'valid' })
    },
  })
  const methods = ['share_settings_get', 'share_list', 'share_settings_set'].map((name) => ({ name, params: [], result: { schema: {} } }))
  useConnection.setState({ discovery: { phase: 'ready', capabilities: null, unavailable: new Set(), document: { methods, 'x-theuth': { events: [], subscriptions: [] } } as never } })
  usePublicShares.getState().setStatus({ domain: 'tun.zip', state: { state: 'attached' }, clock_off_ms: null } as never)

  await mount(DomainsTab)
  await vi.waitFor(() => expect(document.querySelector('[data-terms-needed]')?.textContent).toBe('Accept the terms of tun.zip above before reserving a name.'))
  expect(button('Accept')!.disabled).toBe(true)

  await typeName('sky')
  await vi.waitFor(() => expect(button('Reserve')!.disabled).toBe(false))
  await act(async () => button('Reserve')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-reserve-error]')?.textContent).toBe('Accept the terms of tun.zip above before reserving a name.'))
  expect(document.querySelector('[data-reserve-error]')?.getAttribute('role')).toBe('alert')

  await act(async () => document.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click())
  await act(async () => button('Accept')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-terms-accepted]')?.textContent).toBe('Accepted revision 2026-11-23'))
  expect(calls.filter(([m]) => m === 'share_terms_accept')).toEqual([['share_terms_accept', ['z6mkedge', '2026-11-23']]])
  expect(document.querySelector('[data-reserve-error]')).toBeNull()
  expect(document.querySelector('[data-terms-needed]')).toBeNull()
})

test('Self-hosted edge helpers: mode mapping, client prefix check, and ticket summary formatting', () => {
  expect(edgeModeOf(undefined)).toBe('default')
  expect(edgeModeOf('default')).toBe('default')
  expect(edgeModeOf('none')).toBe('none')
  expect(edgeModeOf('theuthedgeabc123')).toBe('custom')

  expect(edgeTicketProblem('')).toBe('Paste a share edge ticket starting with theuthedge')
  expect(edgeTicketProblem('https://edge.example.com')).toBe('Edge tickets start with theuthedge')
  expect(edgeTicketProblem('theuthedge')).toBe('Paste the full theuthedge… ticket')
  expect(edgeTicketProblem('theuthedgeabc def')).toBe('Tickets cannot contain spaces or line breaks')
  expect(edgeTicketProblem('  theuthedgeabc123456\n')).toBeNull()

  expect(edgeSummaryText(null)).toBeNull()
  expect(edgeSummaryText(undefined)).toBeNull()
  expect(edgeSummaryText({ endpoint_id: '72f4d775', relay_host: 'iroh.relay.theuth.io', has_invite: false })).toBe('key 72f4d775… · relay iroh.relay.theuth.io')
  expect(edgeSummaryText({ endpoint_id: 'a1b2c3d4', relay_host: 'relay.myhost.example', has_invite: true })).toBe('key a1b2c3d4… · relay relay.myhost.example · with invite')
  expect(edgeSummaryText({ endpoint_id: 'a1b2c3d4', relay_host: null, has_invite: false })).toBe('key a1b2c3d4…')
})

/** Types `value` into the edge ticket textarea the way React sees it. */
async function typeTicket(value: string) {
  const area = document.querySelector<HTMLTextAreaElement>('[aria-label="Edge ticket"]')!
  const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!
  await act(async () => {
    set.call(area, value)
    area.dispatchEvent(new Event('input', { bubbles: true }))
  })
}

test('Domains › Edge chooser: switch to self-hosted ticket, Off, and back to default; validates prefix, invalidates queries, and shows live status', async () => {
  vi.mocked(toast.success).mockClear()
  vi.mocked(toast.error).mockClear()
  let currentEdge = 'default'
  let currentSummary: { endpoint_id: string; relay_host: string | null; has_invite: boolean } | null = {
    endpoint_id: '72f4d775',
    relay_host: 'iroh.relay.theuth.io',
    has_invite: false,
  }
  let currentDomain = 'tun.zip'
  const CUSTOM_TICKET = 'theuthedgeabzpjv3v4geij2u6gslbt42qbetwihld3nt3fofa5yests3j3dqdqaiadvuhi5dqom5c6l3jojxwqltsmvwgc6joorugk5lunaxgs3zpaa'

  const calls = client({
    share_settings_get: () => ({
      enabled: true,
      edge: currentEdge,
      configured: currentEdge !== 'none',
      edge_summary: currentSummary,
      mesh_id: null,
    }),
    share_settings_set: ([enabled, edge]) => {
      expect(enabled).toBeNull()
      currentEdge = String(edge)
      if (currentEdge === 'none') {
        currentSummary = null
      } else if (currentEdge === 'default') {
        currentSummary = { endpoint_id: '72f4d775', relay_host: 'iroh.relay.theuth.io', has_invite: false }
        currentDomain = 'tun.zip'
      } else {
        currentSummary = { endpoint_id: 'deadbeef', relay_host: 'relay.self.example', has_invite: true }
        currentDomain = 'share.self.example'
      }
      return {
        enabled: true,
        edge: currentEdge,
        configured: currentEdge !== 'none',
        edge_summary: currentSummary,
        mesh_id: null,
      }
    },
    share_terms_get: () => ({ ...TERMS, domain: currentDomain, accepted: false }),
    share_names_list: () => [],
  })
  const methods = ['share_settings_get', 'share_list', 'share_settings_set'].map((name) => ({ name, params: [], result: { schema: {} } }))
  useConnection.setState({ discovery: { phase: 'ready', capabilities: null, unavailable: new Set(), document: { methods, 'x-theuth': { events: [], subscriptions: [] } } as never } })
  usePublicShares.getState().setStatus({ edge: '72f4d775', domain: 'tun.zip', state: { state: 'attached' }, clock_off_ms: null } as never)

  await mount(DomainsTab)
  await vi.waitFor(() => expect(document.querySelector('[data-edge-summary]')?.textContent).toBe('key 72f4d775… · relay iroh.relay.theuth.io'))
  expect(document.querySelector('[data-edge-status]')?.textContent).toContain('tun.zip · Connected')
  expect(button('Save')!.disabled).toBe(true)

  // Choose Self-hosted edge: helper text appears, empty ticket keeps Save disabled.
  await act(async () => button('Self-hosted edge')!.click())
  expect(text()).toContain('theuth-share-edge --config <path> ticket')
  expect(text()).toContain('deploy/share-edge/README.md')
  expect(button('Save')!.disabled).toBe(true)

  // Invalid prefix triggers client validation and keeps Save disabled.
  await typeTicket('https://not-a-ticket.example')
  expect(document.querySelector('[data-edge-problem]')?.textContent).toBe('Edge tickets start with theuthedge')
  expect(button('Save')!.disabled).toBe(true)

  // Valid ticket (with surrounding whitespace) enables Save and calls share_settings_set(null, trimmed).
  const settingsBefore = calls.filter(([m]) => m === 'share_settings_get').length
  const termsBefore = calls.filter(([m]) => m === 'share_terms_get').length
  const namesBefore = calls.filter(([m]) => m === 'share_names_list').length
  await typeTicket(`  ${CUSTOM_TICKET}\n`)
  expect(document.querySelector('[data-edge-problem]')).toBeNull()
  expect(button('Save')!.disabled).toBe(false)
  await act(async () => button('Save')!.click())

  await vi.waitFor(() => expect(document.querySelector('[data-edge-summary]')?.textContent).toBe('key deadbeef… · relay relay.self.example · with invite'))
  expect(calls.filter(([m]) => m === 'share_settings_set')).toEqual([['share_settings_set', [null, CUSTOM_TICKET]]])
  expect(calls.filter(([m]) => m === 'share_settings_get').length).toBeGreaterThan(settingsBefore)
  expect(calls.filter(([m]) => m === 'share_terms_get').length).toBeGreaterThan(termsBefore)
  expect(calls.filter(([m]) => m === 'share_names_list').length).toBeGreaterThan(namesBefore)
  expect(toast.success).toHaveBeenCalledWith('Using self-hosted edge')

  // Live share.status@1 update reflects immediately in the Edge section.
  await act(async () => {
    usePublicShares.getState().setStatus({ edge: 'deadbeef', domain: 'share.self.example', state: { state: 'attached' }, clock_off_ms: null } as never)
  })
  expect(document.querySelector('[data-edge-status]')?.textContent).toContain('share.self.example · Connected')

  // Switch to Off -> share_settings_set(null, 'none').
  await act(async () => button('Off')!.click())
  expect(button('Save')!.disabled).toBe(false)
  await act(async () => button('Save')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-edge-summary]')).toBeNull())
  await act(async () => {
    usePublicShares.getState().setStatus({ edge: '', domain: null, state: { state: 'idle' }, clock_off_ms: null } as never)
  })
  expect(document.querySelector('[data-edge-status]')?.textContent).toContain('No sharing edge configured')
  expect(calls.filter(([m]) => m === 'share_settings_set').at(-1)).toEqual(['share_settings_set', [null, 'none']])

  // Switch back to theuth default edge -> share_settings_set(null, 'default').
  await act(async () => button('theuth default edge')!.click())
  await act(async () => button('Save')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-edge-summary]')?.textContent).toBe('key 72f4d775… · relay iroh.relay.theuth.io'))
  expect(calls.filter(([m]) => m === 'share_settings_set').at(-1)).toEqual(['share_settings_set', [null, 'default']])
})

test('Domains › Edge chooser: engine rejection shows inline alert and error notification', async () => {
  vi.mocked(toast.error).mockClear()
  client({
    share_settings_set: () => {
      throw new RpcError(-32000, 'not a share edge ticket: invalid encoding')
    },
  })
  await mount(() => h(EdgeSection, { settings: { enabled: true, edge: 'default', configured: true, edge_summary: null, mesh_id: null }, loading: false }))
  await act(async () => button('Self-hosted edge')!.click())
  await typeTicket('theuthedgebadticket')
  await act(async () => button('Save')!.click())
  await vi.waitFor(() => expect(document.querySelector('[data-edge-error]')?.textContent).toBe('not a share edge ticket: invalid encoding'))
  expect(toast.error).toHaveBeenCalledWith('not a share edge ticket: invalid encoding')
})
