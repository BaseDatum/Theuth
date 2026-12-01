import '@/components/settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import type { Api } from '@/rpc/bindings/client'
import { useConnection } from '@/store/connection'
import { usePublicShares } from '@/store/public-shares'
import { applyStopped, takePassword } from './actions'
import { PublicSharePill } from './PublicSharePill'
import type { Share, Stopped } from './wire'

vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), success: vi.fn(), warning: vi.fn() }) }))

const live = (id: string, over: Partial<Share> = {}): Share => ({
  id,
  engine: 'e1',
  edge: 'edge1',
  domain: 'tun.zip',
  host: `${id}.sky.tun.zip`,
  path: '/',
  url: `https://${id}.sky.tun.zip/`,
  source: { port: 5173 },
  access: 'public',
  interstitial: true,
  created_ms: 1,
  live_ms: 1,
  expires_ms: Date.now() + 41 * 60_000 + 15_000,
  created_by: 'settings',
  approved_by: { approval_id: '', surface: '' },
  state: 'live',
  stopped_ms: null,
  stopped_by: null,
  ...over,
})

const eventsReceiver = (): Share =>
  live('rx', {
    host: 'events.sky.tun.zip',
    path: '/',
    url: 'https://events.sky.tun.zip/',
    source: 'receiver',
    interstitial: false,
    expires_ms: null,
  })

let root: Root | undefined
afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  document.body.innerHTML = ''
  usePublicShares.getState().reset()
  usePublicShares.getState().setEdgePending(null)
  useConnection.setState({ api: null })
})

const pill = () => document.querySelector<HTMLElement>('[data-public-share-pill]')
const popover = () => document.querySelector<HTMLElement>('[data-public-share-popover]')
const trigger = () => document.querySelector<HTMLButtonElement>('[data-public-share-trigger]')
const inlineStop = () => document.querySelector<HTMLButtonElement>('[data-public-share-stop]')

async function mount(compact = false) {
  const el = document.createElement('div')
  document.body.append(el)
  root = createRoot(el)
  await act(async () => root!.render(h(PublicSharePill, { compact })))
}

function engine(rows: Share[], edge_pending: string | null = null) {
  const calls: [string, unknown[]][] = []
  const api = {
    share_stop: async (id: string): Promise<Stopped> => {
      calls.push(['share_stop', [id]])
      const targets = id === 'all' ? rows.filter((s) => s.source !== 'receiver') : rows.filter((s) => s.id === id)
      for (const s of targets) usePublicShares.getState().changed({ ...s, state: 'stopped', stopped_by: 'user' })
      return { stopped: targets.length, edge_pending }
    },
  }
  useConnection.setState({ api: api as unknown as Api })
  usePublicShares.getState().replace(rows)
  return calls
}

test('single temporary share shows amber pill with host + countdown; inline Stop stops immediately and hides pill', async () => {
  const calls = engine([live('demo')])
  await mount()
  expect(pill()?.textContent).toContain('Public · demo.sky.tun.zip · 41m')
  expect(pill()?.dataset.danger).toBeUndefined()

  await act(async () => inlineStop()!.click())
  expect(calls).toEqual([['share_stop', ['all']]])
  expect(pill()).toBeNull()
})

test('permanent events receiver share is excluded from the pill and untouched by Stop all', async () => {
  const rx = eventsReceiver()
  const tmp = live('demo')
  // Only events receiver live -> no pill at all.
  engine([rx])
  await mount()
  expect(pill()).toBeNull()

  // With both events receiver and a temporary share -> only temporary share shows, and Stop stops only the temporary share.
  let calls: [string, unknown[]][] = []
  await act(async () => {
    calls = engine([rx, tmp])
  })
  expect(pill()?.textContent).toContain('Public · demo.sky.tun.zip · 41m')

  await act(async () => inlineStop()!.click())
  expect(calls).toEqual([['share_stop', ['all']]])
  expect(usePublicShares.getState().shares.rx?.state).toBe('live')
  expect(usePublicShares.getState().shares.demo?.state).toBe('stopped')
  expect(pill()).toBeNull()
})

test('multiple shares show count + soonest countdown; popover lists each share with per-share Stop and Stop all', async () => {
  const now = Date.now()
  const a = live('demo', { expires_ms: now + 7 * 3_600_000 + 10_000 })
  const b = live('docs', { host: 'sky.tun.zip', path: '/docs', source: { dir: '/srv/docs' }, expires_ms: now + 41 * 60_000 + 15_000 })
  const calls = engine([a, b])
  usePublicShares.getState().setTraffic({ type: 'ShareTraffic', id: 'demo', visitors: 5, requests: 38, last_ms: now })
  usePublicShares.getState().setTraffic({ type: 'ShareTraffic', id: 'docs', visitors: 1, requests: 2, last_ms: now })

  await mount()
  expect(pill()?.textContent).toContain('Public · 2 shares · 41m')

  await act(async () => trigger()!.click())
  const pop = popover()!
  expect(pop.textContent).toContain('Public on the internet')
  expect(pop.querySelector('[data-share-row="demo"]')?.textContent).toContain('demo.sky.tun.zip')
  expect(pop.querySelector('[data-share-row="demo"]')?.textContent).toContain('port 5173')
  expect(pop.querySelector('[data-share-row="demo"]')?.textContent).toContain('38 req')
  expect(pop.querySelector('[data-share-row="docs"]')?.textContent).toContain('sky.tun.zip/docs')
  expect(pop.querySelector('[data-share-row="docs"]')?.textContent).toContain('dir')
  expect(pop.querySelector('[data-share-row="docs"]')?.textContent).toContain('2 req')
  expect(pop.textContent).toContain('Event endpoints are listed under Events')

  // Per-share Stop stops only that share.
  const stopDocs = pop.querySelector<HTMLButtonElement>('[data-share-row="docs"] button')!
  await act(async () => stopDocs.click())
  expect(calls).toEqual([['share_stop', ['docs']]])
  expect(pill()?.textContent).toContain('Public · demo.sky.tun.zip · 7h')

  // Footer Stop all stops remaining shares.
  await act(async () => pop.querySelector<HTMLButtonElement>('[data-popover-stop-all]')!.click())
  expect(calls).toEqual([
    ['share_stop', ['docs']],
    ['share_stop', ['all']],
  ])
  expect(pill()).toBeNull()
})

test('last 5 minutes switches pill to danger (red) with m:ss countdown and no +1h button', async () => {
  const now = Date.now()
  engine([live('demo', { expires_ms: now + 4 * 60_000 + 12_000 })])
  await mount()
  expect(pill()?.dataset.danger).toBe('true')
  expect(pill()?.textContent).toMatch(/Public · demo\.sky\.tun\.zip · 4:1[12]/)
  expect(pill()?.textContent).not.toContain('+1h')
})

test('edge-pending stop stays amber in the pill across reconnect reset until edge attaches', async () => {
  engine([live('a')], 'edge detached')
  await mount()
  await act(async () => inlineStop()!.click())

  expect(pill()?.dataset.edgePending).toBe('true')
  expect(pill()?.dataset.danger).toBeUndefined()
  expect(pill()?.textContent).toContain('stopping… edge pending')

  await act(async () => usePublicShares.getState().reset())
  expect(pill()?.textContent).toContain('stopping… edge pending')

  const status = (state: 'dialing' | 'attached') =>
    usePublicShares.getState().setStatus({
      type: 'ShareStatus',
      edge: 'edge1',
      domain: 'tun.zip',
      clock_off_ms: null,
      state: state === 'attached' ? { state } : { state, attempt: 1 },
    })
  await act(async () => status('dialing'))
  expect(pill()).not.toBeNull()
  await act(async () => status('attached'))
  expect(pill()).toBeNull()
})

test('tray Stop all reports edge_pending to the pill', async () => {
  await mount()
  await act(async () => applyStopped('all', { stopped: 0, edge_pending: 'refused: 503' }))
  expect(pill()?.textContent).toContain('stopping… edge pending')
  await act(async () => trigger()!.click())
  expect(popover()?.textContent).toContain('refused: 503')
  await act(async () => applyStopped('all', { stopped: 0, edge_pending: null }))
  expect(pill()).toBeNull()
})

test('phone compact mode shows Public · 41m and opens sheet on tap', async () => {
  engine([live('demo')])
  await mount(true)
  expect(pill()?.dataset.compact).toBe('')
  expect(pill()?.textContent).toBe('Public · 41m')
  await act(async () => pill()!.click())
  expect(popover()?.textContent).toContain('Public on the internet')
  expect(popover()?.textContent).toContain('demo.sky.tun.zip')
})

test('FIX-A M9: the password comes from share_password once per share, then never again', async () => {
  const asked: string[] = []
  useConnection.setState({
    api: { share_password: async (id: string) => (asked.push(id), 'hunter2-generated') } as unknown as Api,
  })
  expect(await takePassword('s1')).toBe('hunter2-generated')
  expect(await takePassword('s1')).toBeNull()
  expect(asked).toEqual(['s1'])
  if (typeof localStorage !== 'undefined') expect(JSON.stringify({ ...localStorage })).not.toContain('hunter2')

  useConnection.setState({ api: { share_password: async () => null } as unknown as Api })
  expect(await takePassword('s2', 'from-published')).toBe('from-published')
  useConnection.setState({ api: { share_password: async () => Promise.reject(new Error('owner only')) } as unknown as Api })
  expect(await takePassword('s3')).toBeNull()
})
